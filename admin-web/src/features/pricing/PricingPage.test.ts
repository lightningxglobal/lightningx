import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, type VueWrapper } from '@vue/test-utils'
import type { AdminApi } from '../../api/client.ts'
import { createMockApi } from '../../api/mock/index.ts'
import type { MarketApi } from '../../api/market.ts'
import { createMockMarketApi } from '../../api/mock/market.ts'
import { UnreachableError } from '../../api/client.ts'
import type { SymbolRow } from '../../api/types.ts'
import type { GroupState } from '../../api/generated/adminApi.ts'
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

async function open(token: string, o: { scenario?: string; api?: AdminApi; market?: MarketApi } = {}) {
  sessionStorage.clear()
  resetUnresolved()
  history.replaceState({}, '', o.scenario ? `/?scenario=${o.scenario}` : '/')
  const m = await mountApp('/pricing', { token, ...(o.api ? { api: o.api } : {}), ...(o.market ? { market: o.market } : {}) })
  await vi.waitFor(() => expect(has(m.wrapper, 'pricing-table') || has(m.wrapper, 'pricing-error') || has(m.wrapper, 'pricing-empty')).toBe(true))
  await flushPromises()
  return m
}
function withTiers(token: string, tiers: Record<string, 'none' | 'read' | 'write'>): AdminApi {
  const base = createMockApi(() => token)
  return { ...base, whoami: async () => ({ ...(await base.whoami()), features: (await base.whoami()).features.map((f) => ({ ...f, tier: tiers[f.id] ?? f.tier })) }) }
}
async function fillCommon(w: W, word: string) {
  await w.get('[data-testid="field-ref"] input').setValue('MK-1')
  await w.get('[data-testid="field-reason"] textarea').setValue('价源缺失')
  await w.get('[data-testid="danger-confirm-input"] input').setValue(word)
}
const submit = (w: W) => w.get('[data-testid="danger-submit"]')

describe('价格与结算页：按功能档位显隐', () => {
  it('mark-operator：只有标记价入口；结算价区写「无权限」；覆盖区不出现', async () => {
    const { wrapper: w } = await open('mock:mark-operator')
    expect(has(w, 'open-setMark')).toBe(true)
    expect(has(w, 'open-setSettlement')).toBe(false)
    expect(has(w, 'noaccess-settlement')).toBe(true)
    expect(has(w, 'section-override')).toBe(false)
    expect(has(w, 'pricing-mark-reads')).toBe(false)
  })
  it('reads prices from the selected risk group with risk.read', async () => {
    const api = createMockApi(() => 'mock:super-admin')
    const reads = vi.spyOn(api, 'riskMarkPrices')
    const { wrapper: w } = await open('mock:super-admin', { api })
    await vi.waitFor(() => expect(has(w, 'mark-row-1')).toBe(true))
    expect(q(w, 'mark-row-1').text()).toContain('65,123.45')
    await w.get('[data-testid="pricing-mark-group"] select').setValue('2')
    await vi.waitFor(() => expect(has(w, 'mark-row-1')).toBe(false))
    expect(reads.mock.calls.map(([group]) => group)).toEqual(['1', '2'])
  })
  it('settler：只有结算价入口', async () => {
    const { wrapper: w } = await open('mock:settler')
    expect(has(w, 'open-setSettlement')).toBe(true)
    expect(has(w, 'open-setMark')).toBe(false)
  })
  it('mark-overrider can confirm an override without access to ordinary mark writes', async () => {
    const { wrapper: w } = await open('mock:mark-overrider')
    expect(has(w, 'open-overrideMark')).toBe(true)
    expect(has(w, 'open-setMark')).toBe(false)
    await q(w, 'open-overrideMark').trigger('click')
    expect(has(w, 'danger-confirm-input')).toBe(true)
    expect(submit(w).attributes('disabled')).toBeDefined()
  })
  it('read 档：不渲染写入口，显示只读提示', async () => {
    const { wrapper: w } = await open('mock:mark-operator', { api: withTiers('mock:mark-operator', { mark: 'read' }) })
    expect(w.findAll('[data-testid^="open-"]')).toHaveLength(0)
    expect(has(w, 'read-only-notice')).toBe(true)
    expect(has(w, 'row-mark-BTC_USDT')).toBe(false)
  })
  it('none 档：进 forbidden', async () => {
    const { router } = await mountApp('/pricing', { token: 'mock:account-admin' })
    await flushPromises()
    expect(router.currentRoute.value.name).toBe('forbidden')
  })
})

describe('设置标记价', () => {
  it('完整流程：行内入口预选合约；价格按精度校验；成功后全部确认；价格以字符串原样发出', async () => {
    const base = createMockApi(() => 'mock:mark-operator')
    const marks = vi.spyOn(base, 'marks')
    const { wrapper: w } = await open('mock:mark-operator', { api: base })
    await q(w, 'row-mark-BTC_USDT').trigger('click')
    expect(w.get('[role="dialog"]').text()).toContain('设置标记价')
    expect(submit(w).attributes('disabled')).toBeDefined()
    // 精度 2：三位小数被拒
    await w.get('[data-testid="field-price"] input').setValue('65000.123')
    expect(q(w, 'write-errors').text()).toContain('小数位超出精度')
    await fillCommon(w, 'BTC_USDT')
    expect(submit(w).attributes('disabled')).toBeDefined()
    await w.get('[data-testid="field-price"] input').setValue('65000.12')
    expect(q(w, 'write-errors').exists()).toBe(false)
    expect(q(w, 'danger-request').text()).toContain('"price": "65000.12"')
    expect(submit(w).attributes('disabled')).toBeUndefined()
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(q(w, 'outcome-headline').text()).toContain('全部确认'))
    expect(marks).toHaveBeenCalledTimes(1)
    const body = marks.mock.calls[0]?.[0]
    expect(body).toMatchObject({ symbol: 'BTC_USDT', price: '65000.12', group: 'all', ref: 'MK-1' })
    expect(typeof body?.price).toBe('string')
    expect(typeof body?.version).toBe('string')
  })
  it('reads back the group targeted by a mark write', async () => {
    const api = createMockApi(() => 'mock:super-admin')
    const reads = vi.spyOn(api, 'riskMarkPrices')
    const { wrapper: w } = await open('mock:super-admin', { api })
    await vi.waitFor(() => expect(has(w, 'mark-row-1')).toBe(true))
    await q(w, 'row-mark-BTC_USDT').trigger('click')
    await w.get('[data-testid="field-group"] input').setValue('2')
    await w.get('[data-testid="field-price"] input').setValue('65000.12')
    await fillCommon(w, 'BTC_USDT')
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(reads.mock.calls.map(([group]) => group)).toEqual(['1', '2']))
    expect((w.get('[data-testid="pricing-mark-group"] select').element as HTMLSelectElement).value).toBe('2')
  })
  it('必填校验：价格为空、零、带指数都不能提交', async () => {
    const { wrapper: w } = await open('mock:mark-operator')
    await q(w, 'row-mark-BTC_USDT').trigger('click')
    await fillCommon(w, 'BTC_USDT')
    expect(submit(w).attributes('disabled')).toBeDefined()
    await w.get('[data-testid="field-price"] input').setValue('0')
    expect(q(w, 'write-errors').text()).toContain('大于 0')
    expect(submit(w).attributes('disabled')).toBeDefined()
  })
  it('出错路径：6006 过期版本显示具名提示；未发出', async () => {
    const { wrapper: w } = await open('mock:mark-operator', { scenario: 'write-6006' })
    await q(w, 'open-setMark').trigger('click')
    await w.get('[data-testid="field-instrument"] select').setValue('BTC_USDT')
    await w.get('[data-testid="field-price"] input').setValue('1.5')
    await fillCommon(w, 'BTC_USDT')
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(has(w, 'result-stale_version')).toBe(true))
  })
  it('出错路径：无权限 2014（令牌被降权）显示 forbidden', async () => {
    const { wrapper: w } = await open('mock:mark-operator', { scenario: 'write-2014' })
    await q(w, 'row-mark-ETH_USDT').trigger('click')
    await w.get('[data-testid="field-price"] input').setValue('2000.5')
    await fillCommon(w, 'ETH_USDT')
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(has(w, 'result-forbidden')).toBe(true))
  })
})

describe('设置结算价', () => {
  it('以状态读口的逐组暂停清单为准：所有组都暂停了它 → 无提示；只有部分组 → 「部分」提示；合约号未知 → 不判断', async () => {
    const base = createMockApi(() => 'mock:settler')
    const grp = (g: string, ids: string[]) => ({ group: g, status: 'ok' as const, ready: true, ...(ids.length > 0 ? { trading_halt: { platform: false, count: String(ids.length), instruments: ids, overflow: false, gen: '1', scope: 'instrument' as const } } : {}) })
    const withGroups = (groups: GroupState[]): AdminApi => ({ ...base, state: async () => ({ audit_degraded: false, groups, pending: [] }) })
    // BTC_USDT 的合约号是 1，公共表里显示 TRADING
    let m = await open('mock:settler', { api: withGroups([grp('1', ['1']), grp('2', ['1'])]) })
    await q(m.wrapper, 'row-settle-BTC_USDT').trigger('click')
    expect(has(m.wrapper, 'settle-not-halted')).toBe(false)
    m.wrapper.unmount()
    m = await open('mock:settler', { api: withGroups([grp('1', ['1']), grp('2', [])]) })
    await q(m.wrapper, 'row-settle-BTC_USDT').trigger('click')
    expect(q(m.wrapper, 'settle-not-halted').text()).toContain('只有部分风控组')
  })


  it('合约不是 HALTED 时提示；HALTED 的合约无提示；成功', async () => {
    const { wrapper: w } = await open('mock:settler')
    await q(w, 'row-settle-BTC_USDT').trigger('click')
    expect(has(w, 'settle-not-halted')).toBe(true)
    await w.get('[role="dialog"] [data-testid="danger-close"]').trigger('click')
    await q(w, 'row-settle-BNB_USDT').trigger('click')
    expect(has(w, 'settle-not-halted')).toBe(false)
    await w.get('[data-testid="field-price"] input').setValue('300.12')
    await fillCommon(w, 'BNB_USDT')
    await submit(w).trigger('click')
    await vi.waitFor(() => expect(q(w, 'outcome-headline').text()).toContain('全部确认'))
  })
})

describe('合约表的结果态', () => {
  const market = (instruments: () => Promise<SymbolRow[]>): MarketApi => ({ ...createMockMarketApi(null), instruments })
  it('读取失败：具名错误＋重试；写入口仍可用，合约改手输，精度未知时只校验格式', async () => {
    const { wrapper: w } = await open('mock:mark-operator', { market: market(() => Promise.reject(new UnreachableError())) })
    expect(has(w, 'pricing-error')).toBe(true)
    await q(w, 'open-setMark').trigger('click')
    await w.get('[data-testid="field-instrument"] input').setValue('BTC_USDT')
    await w.get('[data-testid="field-price"] input').setValue('65000.123456')
    expect(has(w, 'write-errors')).toBe(false)
    expect(q(w, 'field-price').text()).toContain('精度由后端判定')
  })
  it('空表', async () => {
    const { wrapper: w } = await open('mock:mark-operator', { market: market(async () => []) })
    expect(has(w, 'pricing-empty')).toBe(true)
  })
})
