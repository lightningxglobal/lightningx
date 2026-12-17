import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import type { AdminApi } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { resetUnresolved } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'

const PINNER = 'mock:tier-pinner'
type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()
const input = (w: W, id: string) => w.get(`[data-testid="${id}"] input`)

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

async function open(token = PINNER, scenario?: string, api?: AdminApi) {
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', scenario ? `/?scenario=${scenario}` : '/')
  const m = await mountApp('/accounts', { token, ...(api ? { api } : {}) })
  await vi.waitFor(() => expect(has(m.wrapper, 'accounts-page')).toBe(true))
  await flushPromises()
  return m
}
async function load(w: W, account: string) {
  await input(w, 'tier-account').setValue(account)
  await q(w, 'tier-load').trigger('click')
  await flushPromises()
}
const confirmWith = (w: W, word: string) => w.get('[data-testid="danger-confirm-input"] input').setValue(word)
const submit = (w: W) => w.get('[data-testid="danger-submit"]')
const disabled = (w: W) => submit(w).attributes('disabled') !== undefined
const body = (w: W) => w.get('[data-testid="danger-request"] pre').text()
async function fillCommon(w: W) {
  await input(w, 'field-ref').setValue('INC-310')
  await w.get('[data-testid="field-reason"] textarea').setValue('做市商协议')
}
async function startPin(w: W, account: string, tier: string) {
  await load(w, account)
  await q(w, 'open-pinTier').trigger('click')
  await flushPromises()
  await w.get('[data-testid="field-tier-value"] select').setValue(tier)
  await fillCommon(w)
  await confirmWith(w, account)
}

describe('账户等级卡：读', () => {
  it('区分尚无等级记录的默认零档', async () => {
    const api = createMockApi(() => PINNER)
    vi.spyOn(api, 'getAccountTier').mockResolvedValue({
      status: 'ok', account: '9001', tier: '0', pinned: false, assignment_status: 'default_zero',
    })
    const { wrapper: w } = await open(PINNER, undefined, api)
    await load(w, '9001')
    expect(q(w, 'tier-current').text()).toContain('默认等级，尚无分配记录')
  })
  it('固定的账户：当前等级、已固定、固定记录、规则等级与版本都按字符串原样显示', async () => {
    const { wrapper: w } = await open()
    await load(w, '9001')
    expect(q(w, 'tier-current').text()).toBe('7')
    expect(q(w, 'tier-pinned').text()).toContain('已固定')
    expect(q(w, 'tier-pin-record').text()).toContain('tara')
    expect(q(w, 'tier-pin-record').text()).toContain('market maker agreement')
    expect(q(w, 'tier-computed').text()).toBe('3')
    expect(q(w, 'tier-rules').text()).toBe('r12')
    expect(has(w, 'open-unpinTier')).toBe(true)
  })

  it('自动的账户：未固定、没有固定记录与取消固定按钮；账户不存在是具名提示', async () => {
    const { wrapper: w } = await open()
    await load(w, '9002')
    expect(q(w, 'tier-pinned').text()).toContain('未固定')
    expect(has(w, 'tier-pin-record')).toBe(false)
    expect(has(w, 'open-pinTier')).toBe(true)
    expect(has(w, 'open-unpinTier')).toBe(false)
    await load(w, '12345')
    expect(has(w, 'tier-notFound')).toBe(true)
  })

  it('具名状态：not_supported 写「等级服务暂不支持」且没有写按钮', async () => {
    const { wrapper: w } = await open(PINNER, 'tier-not-supported')
    await load(w, '9001')
    expect(q(w, 'tier-not_supported').text()).toContain('等级服务暂不支持')
    expect(has(w, 'open-pinTier')).toBe(false)
    for (const [sc, id] of [['tier-unauthorized', 'unauthorized'], ['tier-unknown', 'unknown'], ['tier-unavailable', 'unavailable'], ['tier-not-configured', 'not_configured']] as const) {
      const m = await open(PINNER, sc)
      await load(m.wrapper, '9001')
      expect(has(m.wrapper, `tier-${id}`), id).toBe(true)
    }
  })

  it('只读档：能读但没有按钮；account-admin 没有 risk.read，读不到并有具名提示', async () => {
    const base = createMockApi(() => 'mock:super-admin')
    const ro: AdminApi = { ...base, whoami: async () => ({ ...(await base.whoami()), features: (await base.whoami()).features.map((f) => (f.id === 'tier.pin' ? { ...f, tier: 'read' as const } : f)) }) }
    const r = await open('mock:super-admin', undefined, ro)
    await load(r.wrapper, '9001')
    expect(q(r.wrapper, 'tier-current').text()).toBe('7')
    expect(has(r.wrapper, 'open-pinTier')).toBe(false)
    const a = await open('mock:account-admin')
    await load(a.wrapper, '9001')
    expect(q(a.wrapper, 'tier-forbidden').text()).toContain('risk.read')
  })

  it('tier-pinner 能进账户页，没有冻结等入口', async () => {
    const { wrapper: w } = await open()
    expect(has(w, 'section-tier')).toBe(true)
    expect(has(w, 'open-freezeUser')).toBe(false)
  })
})

describe('固定与取消固定', () => {
  it('固定：高危告警、键入账户号才能提交、请求体 tier 是字符串且不带组；成功后回执与重读的等级一致', async () => {
    const { wrapper: w } = await open()
    await load(w, '9002')
    await q(w, 'open-pinTier').trigger('click')
    await flushPromises()
    expect(has(w, 'tier-high-risk')).toBe(true)
    await fillCommon(w)
    await confirmWith(w, '9002')
    expect(disabled(w)).toBe(true) // 还没选等级
    await w.get('[data-testid="field-tier-value"] select').setValue('12')
    expect(disabled(w)).toBe(false)
    expect(body(w)).toContain('"tier": "12"')
    expect(body(w)).not.toContain('group')
    expect(w.get('[data-testid="danger-request"]').text()).toContain('POST /api/pri/v1/admin/accounts/9002/tier/pin')
    await confirmWith(w, '9003')
    expect(disabled(w)).toBe(true)
    await confirmWith(w, '9002')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'tier-applied').text()).toContain('已固定，当前等级 12')
    await vi.waitFor(() => expect(q(w, 'tier-current').text()).toBe('12'))
    expect(q(w, 'tier-pinned').text()).toContain('已固定')
  })

  it('取消固定：成功后重读，恢复规则算出的等级', async () => {
    const { wrapper: w } = await open()
    await load(w, '9001')
    await q(w, 'open-unpinTier').trigger('click')
    await flushPromises()
    expect(has(w, 'field-tier-value')).toBe(false)
    await fillCommon(w)
    await confirmWith(w, '9001')
    expect(body(w)).not.toContain('"tier"')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'tier-applied').text()).toContain('已取消固定，当前等级 3')
    await vi.waitFor(() => expect(q(w, 'tier-current').text()).toBe('3'))
    expect(has(w, 'open-unpinTier')).toBe(false)
  })

  it('目标等级越界不能提交（只认 0..15 的整数字符串）', async () => {
    const { wrapper: w } = await open()
    await startPin(w, '9002', '15')
    expect(disabled(w)).toBe(false)
    // 直接改表单里的值（下拉选不出的越界值）：校验拦住
    const dlg = w.get('[data-testid="field-tier-value"] select').element as HTMLSelectElement
    for (const bad of ['16', '07', '-1', '1.5', '']) {
      const o = document.createElement('option')
      o.value = bad
      dlg.appendChild(o)
      await w.get('[data-testid="field-tier-value"] select').setValue(bad)
      expect(disabled(w), bad).toBe(true)
    }
  })

  it('下游业务拒绝：具名 reason 原样显示，什么都没改', async () => {
    const { wrapper: w } = await open()
    await startPin(w, '9004', '5')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'result-tier_refused').exists()).toBe(true)
    expect(q(w, 'tier-refused-rejected').text()).toContain('rejected')
    expect(has(w, 'tier-applied')).toBe(false)
  })

  it('等级服务暂不支持固定：200 applied:false 是提示不是错误', async () => {
    const base = createMockApi(() => PINNER)
    const api: AdminApi = { ...base, pinAccountTier: async (_a, b) => ({ replayed: false, derived_request_id: 'adm-1', ref: b.ref, applied: false, result: 'not_supported', message: 'x' }) }
    const { wrapper: w } = await open(PINNER, undefined, api)
    await startPin(w, '9002', '4')
    await submit(w).trigger('click')
    await flushPromises()
    expect(q(w, 'tier-not-supported-result').text()).toContain('等级服务暂不支持固定')
    expect(has(w, 'tier-applied')).toBe(false)
    expect(has(w, 'result-tier_unknown')).toBe(false)
  })

  it('9001 tier_unknown：保守文案不说未发出；同键重放收口为成功并重读', async () => {
    const { wrapper: w } = await open()
    await startPin(w, '9005', '9')
    await submit(w).trigger('click')
    await flushPromises()
    const t = q(w, 'result-tier_unknown').text()
    expect(t).toContain('结果未知')
    expect(t).toContain('同一键可重试收口')
    expect(t).toContain('先重读等级')
    expect(t).not.toContain('未发出')
    await w.get('[data-testid="danger-replay"]').trigger('click')
    await flushPromises()
    expect(q(w, 'tier-applied').text()).toContain('已固定，当前等级 9')
    await vi.waitFor(() => expect(q(w, 'tier-current').text()).toBe('9'))
  })

  it('写请求只发一次：双击提交只调用一次', async () => {
    const base = createMockApi(() => PINNER)
    let n = 0
    const api: AdminApi = { ...base, pinAccountTier: async (a, b, o) => { n += 1; return base.pinAccountTier(a, b, o) } }
    const { wrapper: w } = await open(PINNER, undefined, api)
    await startPin(w, '9002', '4')
    await submit(w).trigger('click')
    await submit(w).trigger('click')
    await flushPromises()
    expect(n).toBe(1)
  })
})
