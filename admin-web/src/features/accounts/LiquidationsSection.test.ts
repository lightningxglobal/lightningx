import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { resetUnresolved } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'

type W = VueWrapper
const q = (w: W, id: string) => w.find(`[data-testid="${id}"]`)
const has = (w: W, id: string) => q(w, id).exists()

afterEach(() => {
  document.body.innerHTML = ''
  localStorage.clear()
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', '/')
})

async function open(token: string, scenario?: string) {
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', scenario ? `/?scenario=${scenario}` : '/')
  const m = await mountApp('/accounts', { token })
  await vi.waitFor(() => expect(has(m.wrapper, 'accounts-page')).toBe(true))
  await flushPromises()
  return m
}

describe('账户与用户页：强平进行中（只要 state.read）', () => {
  it('account-admin（没有 risk.read）直接看到清单并能点「重试强平」，重试后清单重读', async () => {
    const { wrapper: w } = await open('mock:account-admin')
    await vi.waitFor(() => expect(has(w, 'liq-row-9002-0')).toBe(true))
    expect(q(w, 'liq-row-9002-0').text()).toContain('卡住')
    await w.get('[data-testid="liq-retry-9002-0"]').trigger('click')
    await flushPromises()
    expect(q(w, 'retry-target').text()).toContain('9002')
    expect(q(w, 'retry-target').text()).toContain('全仓池')
    await w.get('[data-testid="field-ref"] input').setValue('INC-7')
    await w.get('[data-testid="field-reason"] textarea').setValue('卡住')
    await w.get('[data-testid="danger-confirm-input"] input').setValue('9002:0')
    await w.get('[data-testid="danger-submit"]').trigger('click')
    await flushPromises()
    await vi.waitFor(() => expect(q(w, 'liq-row-9002-0').text()).toContain('进行中'))
  })

  it('没有 liquidation.retry 写档的角色（tier-pinner）能看清单，没有重试按钮', async () => {
    const { wrapper: w } = await open('mock:tier-pinner')
    await vi.waitFor(() => expect(has(w, 'liq-row-9002-0')).toBe(true))
    expect(has(w, 'liq-retry-9002-0')).toBe(false)
  })

  it('换风控组：清单随之重读；下游具名状态照常显示', async () => {
    const { wrapper: w } = await open('mock:account-admin')
    await vi.waitFor(() => expect(has(w, 'liq-row-9002-0')).toBe(true))
    await w.get('[data-testid="liqs-group"] select').setValue('2')
    await vi.waitFor(() => expect(has(w, 'liq-row-9004-6')).toBe(true))
    const m = await open('mock:account-admin', 'reads-not-supported')
    await vi.waitFor(() => expect(has(m.wrapper, 'liqs-not_supported')).toBe(true))
  })
})
