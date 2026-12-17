import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import { resetUnresolved } from '../danger/unresolved.ts'
import { mountApp } from '../../test-utils.ts'
import { BOOTSTRAP_CONFIRM, BOOTSTRAP_TEMPLATE, bootstrapTemplateText, checkBootstrapPayload, parseBootstrapContent } from './bootstrapForm.ts'

const ADMIN = 'mock:instrument-admin'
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

async function open(token: string, scenario: string) {
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', `/?scenario=${scenario}`)
  const m = await mountApp('/instruments', { token })
  await vi.waitFor(() => expect(has(m.wrapper, 'catalog-card')).toBe(true))
  await vi.waitFor(() => expect(has(m.wrapper, 'catalog-loading')).toBe(false))
  await flushPromises()
  return m
}
const typeConfirm = (w: W, word: string) => w.get('[data-testid="danger-confirm-input"] input').setValue(word)
const submit = (w: W) => w.get('[data-testid="danger-submit"]')
async function fillCommon(w: W) {
  await input(w, 'field-ref').setValue('GEN-1')
  await w.get('[data-testid="field-reason"] textarea').setValue('first catalog')
}

describe('初始化合约目录：内容的形状（纯函数）', () => {
  it('模板自己通过检查，且解析回同样的内容', () => {
    expect(checkBootstrapPayload({ content: bootstrapTemplateText() })).toEqual([])
    expect(parseBootstrapContent(bootstrapTemplateText())).toEqual(BOOTSTRAP_TEMPLATE)
  })
  it('模板带账户级限制 account_limits（1000／16）；缺了它、少一项、不是正整数、多一项都是 invalid', () => {
    expect(BOOTSTRAP_TEMPLATE.account_limits).toEqual({ max_open_orders: 1000, reduce_only_sweep_keys: 16 })
    const withLimits = (limits: unknown): string => JSON.stringify({ assets: BOOTSTRAP_TEMPLATE.assets, instruments: BOOTSTRAP_TEMPLATE.instruments, ...(limits === undefined ? {} : { account_limits: limits }) })
    expect(checkBootstrapPayload({ content: withLimits({ max_open_orders: 1, reduce_only_sweep_keys: 1 }) })).toEqual([])
    for (const bad of [undefined, 7, [], {}, { max_open_orders: 1000 }, { max_open_orders: 0, reduce_only_sweep_keys: 16 }, { max_open_orders: '1000', reduce_only_sweep_keys: 16 }, { max_open_orders: 1.5, reduce_only_sweep_keys: 16 }, { max_open_orders: 1, reduce_only_sweep_keys: 16, x: 1 }]) {
      expect(checkBootstrapPayload({ content: withLimits(bad) }), JSON.stringify(bad)).toEqual(['bootstrap_content_invalid'])
    }
  })
  it('空文本是 required；不是 JSON、缺列表、列表为空、列表里不是对象、多余的键都是 invalid', () => {
    expect(checkBootstrapPayload({ content: '  ' })).toEqual(['bootstrap_content_required'])
    expect(checkBootstrapPayload(undefined)).toEqual(['bootstrap_content_required'])
    for (const bad of ['{', '[]', '{"assets":[{}]}', '{"assets":[],"instruments":[{}]}', '{"assets":[{}],"instruments":[1]}', '{"assets":[{}],"instruments":[{}],"account_limits":{"max_open_orders":1,"reduce_only_sweep_keys":1},"ref":"x"}']) {
      expect(checkBootstrapPayload({ content: bad }), bad).toEqual(['bootstrap_content_invalid'])
    }
  })
})

describe('初始化合约目录：页面', () => {
  it('目录库为空：只有初始化（没有登记表格），点开后预填模板，键入固定确认词，提交后进入正常目录且合约是已登记', async () => {
    const { wrapper: w } = await open(ADMIN, 'catalog-empty')
    expect(has(w, 'catalog-not-bootstrapped')).toBe(true)
    expect(has(w, 'catalog-table')).toBe(false)
    await q(w, 'open-bootstrapCatalog').trigger('click')
    await flushPromises()
    expect(has(w, 'bootstrap-high-risk')).toBe(true)
    expect(submit(w).attributes('disabled')).toBeDefined() // 还没有 ref、原因、确认
    await fillCommon(w)
    await typeConfirm(w, 'wrong')
    expect(submit(w).attributes('disabled')).toBeDefined()
    await typeConfirm(w, BOOTSTRAP_CONFIRM)
    expect(submit(w).attributes('disabled')).toBeUndefined()
    const body = w.get('[data-testid="danger-request"] pre').text()
    expect(body).toContain('"instrument_id": 10')
    expect(body).toContain('"instrument_id": 20')
    expect(body).toContain('"ref": "GEN-1"')
    expect(body).toContain('"account_limits"')
    expect(body).toContain('"max_open_orders": 1000')
    expect(body).toContain('"reduce_only_sweep_keys": 16')
    expect(q(w, 'field-bootstrap-content').text()).toContain('account_limits（账户级限制，必填')
    await submit(w).trigger('click')
    await flushPromises()
    await vi.waitFor(() => expect(has(w, 'catalog-row-BTC_USDT')).toBe(true))
    expect(q(w, 'catalog-row-BTC_USDT').text()).toContain('已登记')
    expect(q(w, 'catalog-row-ETH_USDT').text()).toContain('已登记')
    for (const code of ['BTC', 'ETH', 'USDT']) expect(has(w, `asset-row-${code}`)).toBe(true)
    expect(has(w, 'catalog-not-bootstrapped')).toBe(false)
  })

  it('内容不是合规的 JSON 时挡住提交并说明', async () => {
    const { wrapper: w } = await open(ADMIN, 'catalog-empty')
    await q(w, 'open-bootstrapCatalog').trigger('click')
    await flushPromises()
    await fillCommon(w)
    await typeConfirm(w, BOOTSTRAP_CONFIRM)
    await w.get('[data-testid="field-bootstrap-content"] textarea').setValue('{"assets":')
    expect(submit(w).attributes('disabled')).toBeDefined()
    expect(w.text()).toContain('内容必须是 JSON 对象')
  })

  it('目录库已有 release（正常场景）：没有初始化入口；没有写档的角色在空库上也看不到按钮', async () => {
    const { wrapper: w } = await open(ADMIN, 'catalog-adopted')
    expect(has(w, 'open-bootstrapCatalog')).toBe(false)
    expect(has(w, 'catalog-not-bootstrapped')).toBe(false)
    const { wrapper: r } = await open('mock:risk-reader', 'catalog-empty')
    expect(has(r, 'catalog-not-bootstrapped')).toBe(true)
    expect(has(r, 'open-bootstrapCatalog')).toBe(false)
  })
})
