import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import type { AdminApi } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { mountApp } from '../../test-utils.ts'
import { ACTIONS } from '../danger/actions.ts'
import { makeRecord, resetUnresolved, UNRESOLVED_KEY } from '../danger/unresolved.ts'

type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const form = { ref: 'INC-42', reason: '演练', group: 'all', instrument: '', intentId: 'adm-1-g2' }

afterEach(() => {
  document.body.innerHTML = ''
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

function seed(...recs: ReturnType<typeof makeRecord>[]) {
  sessionStorage.setItem(UNRESOLVED_KEY, JSON.stringify(recs))
  resetUnresolved()
}
const halt = (key: string, operator: string) => makeRecord('haltAll', 'tradingHalt:all', ACTIONS.haltAll.request(form), key, operator, 1_700_000_000_000)
const cancel = (key: string) => makeRecord('cancelPending', 'cancelPending:adm-1-g2', ACTIONS.cancelPending.request(form), key, 'mock-emergency-stopper', 1_700_000_000_000)

describe('待办视图顶部：未决请求提示', () => {
  it('没有未决请求：不显示', async () => {
    const { wrapper: w } = await mountApp('/pending', { token: 'mock:emergency-stopper' })
    expect(q(w, 'unresolved-banner').exists()).toBe(false)
  })

  it('刷新后：显示「有 N 条未决请求，是否重放核对」；同一操作员重放成功后清除', async () => {
    seed(halt('k-1', 'mock-emergency-stopper'))
    const base = createMockApi(() => 'mock:emergency-stopper')
    const seen: string[] = []
    const api: AdminApi = { ...base, tradingHalt: vi.fn(async (b, o) => (seen.push(o.idempotencyKey), base.tradingHalt(b, o))) }
    const { wrapper: w } = await mountApp('/pending', { token: 'mock:emergency-stopper', api })
    expect(q(w, 'unresolved-count').text()).toBe('有 1 条未决请求，是否重放核对？')
    expect(q(w, 'unresolved-k-1').text()).toContain('POST /api/pri/v1/admin/trading/halt')
    expect(q(w, 'unresolved-k-1').text()).toContain('同键重放')
    await q(w, 'unresolved-replay-k-1').trigger('click')
    await flushPromises()
    expect(seen).toEqual(['k-1'])
    expect(sessionStorage.getItem(UNRESOLVED_KEY)).toBeNull()
    expect(q(w, 'unresolved-banner').exists()).toBe(false)
  })

  it('操作员不一致：只展示，没有重放按钮，也不会发请求', async () => {
    seed(halt('k-2', 'someone-else'))
    const base = createMockApi(() => 'mock:emergency-stopper')
    const api: AdminApi = { ...base, tradingHalt: vi.fn(base.tradingHalt) }
    const { wrapper: w } = await mountApp('/pending', { token: 'mock:emergency-stopper', api })
    expect(q(w, 'unresolved-count').exists()).toBe(true)
    expect(q(w, 'unresolved-replay-k-2').exists()).toBe(false)
    expect(q(w, 'unresolved-other-operator').text()).toContain('someone-else')
    expect(api.tradingHalt).not.toHaveBeenCalled()
    expect(sessionStorage.getItem(UNRESOLVED_KEY)).toContain('k-2') // 记录保留
  })

  it('重放仍然未知：记录保留并显示原因；不清除', async () => {
    seed(halt('k-3', 'mock-emergency-stopper'))
    history.replaceState({}, '', '/?scenario=write-down')
    const { wrapper: w } = await mountApp('/pending', { token: 'mock:emergency-stopper' })
    await q(w, 'unresolved-replay-k-3').trigger('click')
    await flushPromises()
    expect(q(w, 'unresolved-result').text()).toContain('结果未知')
    expect(q(w, 'unresolved-count').exists()).toBe(true)
  })

  it('回读类（取消待办）：按回读核对，没有重放按钮；人工核对后可清除', async () => {
    seed(cancel('k-4'))
    const { wrapper: w } = await mountApp('/pending', { token: 'mock:emergency-stopper' })
    expect(q(w, 'unresolved-k-4').text()).toContain('回读')
    expect(q(w, 'unresolved-replay-k-4').exists()).toBe(false)
    await q(w, 'unresolved-dismiss-k-4').trigger('click')
    expect(q(w, 'unresolved-banner').exists()).toBe(false)
    expect(sessionStorage.getItem(UNRESOLVED_KEY)).toBeNull()
  })

  it('记录被改动（摘要对不上）：显示「记录被改动」，没有重放按钮', async () => {
    const r = halt('k-5', 'mock-emergency-stopper')
    seed({ ...r, body: { ...r.body, reason: '被人改过' } })
    const base = createMockApi(() => 'mock:emergency-stopper')
    const api: AdminApi = { ...base, tradingHalt: vi.fn(base.tradingHalt) }
    const { wrapper: w } = await mountApp('/pending', { token: 'mock:emergency-stopper', api })
    expect(q(w, 'unresolved-tampered').text()).toContain('记录被改动')
    expect(q(w, 'unresolved-replay-k-5').exists()).toBe(false)
    expect(api.tradingHalt).not.toHaveBeenCalled()
  })

  it('记录里的操作员名为空：不允许重放', async () => {
    seed(halt('k-6', ''))
    const { wrapper: w } = await mountApp('/pending', { token: 'mock:emergency-stopper' })
    expect(q(w, 'unresolved-replay-k-6').exists()).toBe(false)
    expect(q(w, 'unresolved-other-operator').exists()).toBe(true)
  })
})
