import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import type { AdminApi } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import { resetUnresolved } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'

type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()
const TOKEN = 'mock:system-account-operator'

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

async function open(token = TOKEN, o: { scenario?: string; api?: AdminApi } = {}) {
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', o.scenario ? `/?scenario=${o.scenario}` : '/')
  const m = await mountApp('/system-accounts', { token, ...(o.api ? { api: o.api } : {}) })
  await vi.waitFor(() => expect(has(m.wrapper, 'sysacct-page')).toBe(true))
  await flushPromises()
  return m
}
const submit = (w: W) => w.get('[data-testid="danger-submit"]')
async function fill(w: W, f: { kind?: string; purpose?: string; rg?: string; label?: string; seq?: string; ref?: string; reason?: string } = {}) {
  await w.get('[data-testid="field-kind"] select').setValue(f.kind ?? 'internal')
  await w.get('[data-testid="field-purpose"] input').setValue(f.purpose ?? 'ops')
  await w.get('[data-testid="field-risk-group"] input').setValue(f.rg ?? '1')
  await w.get('[data-testid="field-label"] input').setValue(f.label ?? 'ops-main')
  if (f.seq) await w.get('[data-testid="field-seq"] input').setValue(f.seq)
  await w.get('[data-testid="field-ref"] input').setValue(f.ref ?? 'SA-1')
  await w.get('[data-testid="field-reason"] textarea').setValue(f.reason ?? '新增运营户')
}
const confirm = (w: W, word: string) => w.get('[data-testid="danger-confirm-input"] input').setValue(word)

describe('系统账户页', () => {
  it('档位：write 才有入口；read 只读；没有读口的说明与本会话记录区', async () => {
    const { wrapper: w } = await open()
    expect(has(w, 'open-openSystemAccount')).toBe(true)
    expect(has(w, 'sysacct-gap')).toBe(true)
    expect(has(w, 'sysacct-empty')).toBe(true)
    document.body.innerHTML = ''
    const base = createMockApi(() => TOKEN)
    const api: AdminApi = { ...base, whoami: async () => ({ ...(await base.whoami()), features: (await base.whoami()).features.map((f) => ({ ...f, tier: f.id === 'sysacct' ? ('read' as const) : f.tier })) }) }
    const r = await open(TOKEN, { api })
    expect(has(r.wrapper, 'open-openSystemAccount')).toBe(false)
    expect(has(r.wrapper, 'read-only-notice')).toBe(true)
  })

  it('开通成功：风控组以 JSON 数发出、其余字符串；回执与本会话记录显示账户号', async () => {
    const base = createMockApi(() => TOKEN)
    const spy = vi.spyOn(base, 'systemAccountOpen')
    const { wrapper: w } = await open(TOKEN, { api: base })
    await q(w, 'open-openSystemAccount').trigger('click')
    expect(submit(w).attributes('disabled')).toBeDefined()
    await fill(w)
    await confirm(w, 'ops-main')
    expect(q(w, 'sysacct-key').text()).toMatch(/sysacct-[0-9a-f]{32}-1/)
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(has(w, 'sysacct-receipt')).toBe(true))
    expect(q(w, 'sysacct-receipt').text()).toContain('账户号 8001')
    const [body, o] = spy.mock.calls[0] ?? []
    expect(body).toEqual({ ref: 'SA-1', reason: '新增运营户', kind: 'internal', purpose: 'ops', risk_group: 1, label: 'ops-main' })
    expect(o?.idempotencyKey).toMatch(/^sysacct-[0-9a-f]{32}-1$/)
    expect(q(w, 'sysacct-table').text()).toContain('8001')
  })

  it('同字段重发落在同一个键：不会多开一个；序号加 1 才是新账户', async () => {
    const base = createMockApi(() => TOKEN)
    const spy = vi.spyOn(base, 'systemAccountOpen')
    const { wrapper: w } = await open(TOKEN, { api: base })
    const run = async (seq?: string) => {
      await q(w, 'open-openSystemAccount').trigger('click')
      await fill(w, seq ? { seq } : {})
      await confirm(w, 'ops-main')
      await submit(w).trigger('click')
      await vi.waitFor(() => expect(has(w, 'sysacct-receipt')).toBe(true))
      const id = q(w, 'sysacct-receipt').text()
      await w.get('[data-testid="danger-close"]').trigger('click')
      return id
    }
    const first = await run()
    const again = await run()
    expect(again).toBe(first)
    expect(spy.mock.calls[0]?.[1].idempotencyKey).toBe(spy.mock.calls[1]?.[1].idempotencyKey)
    const second = await run('2')
    expect(second).not.toBe(first)
    expect(spy.mock.calls[2]?.[1].idempotencyKey).toMatch(/-2$/)
  })

  it('字段校验：风控组非法、标签超长、序号为 0 都不能提交', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-openSystemAccount').trigger('click')
    await fill(w, { rg: '0' })
    await confirm(w, 'ops-main')
    expect(q(w, 'write-errors').text()).toContain('风控组号必须是 1–65535')
    expect(submit(w).attributes('disabled')).toBeDefined()
    await w.get('[data-testid="field-risk-group"] input').setValue('1')
    await w.get('[data-testid="field-label"] input').setValue('x'.repeat(65))
    expect(q(w, 'write-errors').text()).toContain('标签最多 64')
    await w.get('[data-testid="field-label"] input').setValue('ops-main')
    await w.get('[data-testid="field-seq"] input').setValue('0')
    expect(q(w, 'write-errors').text()).toContain('序号必须是')
    expect(submit(w).attributes('disabled')).toBeDefined()
  })

  it('结果未知（9001 provision_failed）：写「状态未知」不写「未开通」；同键重放收口', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-openSystemAccount').trigger('click')
    await fill(w, { label: 'unknown' })
    await confirm(w, 'unknown')
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(has(w, 'result-provision_failed')).toBe(true))
    expect(q(w, 'result-provision_failed').text()).not.toContain('未发出')
    expect(q(w, 'sysacct-table').text()).toContain('状态未知')
    // 关掉再开同一表单：被未决请求挡住，只能重放
    await w.get('[data-testid="danger-close"]').trigger('click')
    await q(w, 'open-openSystemAccount').trigger('click')
    await fill(w, { label: 'unknown' })
    expect(has(w, 'danger-blocked')).toBe(true)
    await w.get('[data-testid="danger-replay"]').trigger('click')
    await vi.waitFor(() => expect(has(w, 'sysacct-receipt')).toBe(true))
    expect(q(w, 'sysacct-table').text()).toContain('已开通')
  })

  it('权威报冲突（409）：显示键冲突说明与序号提示', async () => {
    const { wrapper: w } = await open()
    await q(w, 'open-openSystemAccount').trigger('click')
    await fill(w, { label: 'conflict' })
    await confirm(w, 'conflict')
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(has(w, 'sysacct-key-conflict')).toBe(true))
    expect(q(w, 'sysacct-key-conflict').text()).toContain('序号加 1')
  })

  it('审计降级 9001：不写「未发出」，提示回读核对', async () => {
    const { wrapper: w } = await open(TOKEN, { scenario: 'write-approve-audit-degraded' })
    await q(w, 'open-openSystemAccount').trigger('click')
    await fill(w)
    await confirm(w, 'ops-main')
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(has(w, 'danger-result')).toBe(true))
    expect(q(w, 'danger-result').text()).toContain('状态未知')
  })
})

describe('系统账户清单（账户服务读口）', () => {
  it('清单列出已有账户（原样）；开通成功后重读，新账户出现', async () => {
    const { wrapper: w } = await open()
    await vi.waitFor(() => expect(has(w, 'sysacct-row-7500')).toBe(true))
    expect(q(w, 'sysacct-row-7500').text()).toContain('ins-usdt')
    expect(has(w, 'sysacct-row-8001')).toBe(false)
    await q(w, 'open-openSystemAccount').trigger('click')
    await fill(w)
    await confirm(w, 'ops-main')
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(has(w, 'sysacct-receipt')).toBe(true))
    await vi.waitFor(() => expect(has(w, 'sysacct-row-8001')).toBe(true))
    expect(q(w, 'sysacct-row-8001').text()).toContain('ops-main')
  })
  it('具名降级：不支持时写明，开通表单照常可用', async () => {
    const { wrapper: w } = await open(TOKEN, { scenario: 'reads-not-supported' })
    await vi.waitFor(() => expect(has(w, 'sysacct-read-not_supported')).toBe(true))
    expect(q(w, 'sysacct-read-not_supported').text()).toContain('账户服务暂不支持该读口')
    expect(has(w, 'sysacct-list-empty')).toBe(false)
    expect(has(w, 'open-openSystemAccount')).toBe(true)
  })
  it('出错：清单读取失败写读取失败，不影响开通入口', async () => {
    const base = createMockApi(() => TOKEN)
    const { wrapper: w } = await open(TOKEN, {
      api: {
        ...base,
        listSystemAccounts: async () => {
          throw new Error('boom')
        },
      },
    })
    await vi.waitFor(() => expect(has(w, 'sysacct-read-error')).toBe(true))
    expect(has(w, 'open-openSystemAccount')).toBe(true)
  })
})
